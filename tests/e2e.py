"""Run from the checkout after building the two binaries. Use CFBROUTER_TEST_LOCAL=1 to run without Docker."""

import asyncio
import json
import os
import secrets
import socket
import subprocess
import sys
import tempfile
import threading
import time
from contextlib import ExitStack
from dataclasses import replace
from datetime import datetime, timedelta, timezone
from pathlib import Path
from uuid import uuid4

import httpx
from openai import AsyncOpenAI

from cfbrouter import AsyncClient, Job
from cfbrouter.errors import ConflictError
from cfbrouter.adapters.openai import create_async_openai
from issuer import Issuer

LOCAL = os.getenv("CFBROUTER_TEST_LOCAL") == "1"
NGINX = None if LOCAL else os.getenv("CFBROUTER_TEST_NGINX")
PASSWORD = secrets.token_urlsafe(24)
ROOT = Path(__file__).resolve().parents[1]
BIN = Path(os.environ.get("CFBROUTER_BIN_DIR", ROOT / "target/debug")).resolve()
CHAT = {"model": "chat", "messages": [{"role": "user", "content": "Hello"}]}
SCOPES = [
    "jobs:submit",
    "jobs:read",
    "jobs:cancel",
    "inbox:receive",
    "inbox:ack",
    "inference:direct",
    "models:read",
]


def run(*args):
    return subprocess.check_output(args, text=True, timeout=60).strip()


def container(stack, image, port, *options, command=()):
    cid = run(
        "docker",
        "run",
        "--rm",
        "-d",
        "-p",
        f"127.0.0.1::{port}",
        *options,
        image,
        *command,
    )
    stack.callback(
        subprocess.run, ["docker", "rm", "-f", cid], stdout=subprocess.DEVNULL
    )
    return run("docker", "port", cid, str(port)).split(":")[-1]


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def stop(process):
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()


def start(stack, *args):
    process = subprocess.Popen(args)
    stack.callback(stop, process)
    return process


def serve(stack, backend, url):
    server = start(stack, *backend, "serve")
    for _ in range(100):
        assert server.poll() is None, "backend exited"
        try:
            assert httpx.get(url + "/v1/models").status_code == 401
            return server
        except httpx.ConnectError:
            time.sleep(0.1)
    raise TimeoutError("backend startup")


def external_config(stack, root):
    issuer = Issuer()
    threading.Thread(target=issuer.serve_forever, daemon=True).start()
    stack.callback(issuer.server_close)
    stack.callback(issuer.shutdown)
    redis = container(stack, "redis:7-alpine", 6379)
    password = secrets.token_hex(16)
    rabbit = container(
        stack,
        "rabbitmq:4-alpine",
        5672,
        "-e",
        "RABBITMQ_DEFAULT_USER=test",
        "-e",
        f"RABBITMQ_DEFAULT_PASS={password}",
    )
    for name, value in {
        "redis-url": f"redis://127.0.0.1:{redis}",
        "rabbitmq-url": f"amqp://test:{password}@127.0.0.1:{rabbit}/%2f",
        "web-client": secrets.token_hex(16),
        "device-client": secrets.token_hex(16),
        "token-hmac-key": secrets.token_hex(32),
    }.items():
        (root / name).write_text(value)
    for _ in range(50):
        try:
            with socket.create_connection(
                ("127.0.0.1", int(rabbit)), timeout=1
            ) as sock:
                sock.sendall(b"AMQP\x00\x00\x09\x01")
                if sock.recv(1):
                    break
        except OSError:
            pass
        time.sleep(0.5)
    config = (ROOT / "deploy/config.example.toml").read_text()
    return config.replace("https://id.example.org/tenant", issuer.url).replace(
        "/etc/cfbrouter/secrets", str(root)
    )


def local_config(root):
    encoded = subprocess.check_output(
        [BIN / "cfbrouter", "hash-password"], text=True, input=PASSWORD + "\n"
    ).strip()
    assert encoded.startswith("$argon2id$") and PASSWORD not in encoded
    return f'''[server]
listen = "127.0.0.1:8080"
public_url = "https://llm.example.org"
[storage]
sqlite_path = "{root}/state.sqlite3"
[admin]
password_hash = "{encoded}"
'''


def setup(stack, root):
    config = local_config(root) if LOCAL else external_config(stack, root)
    address = f"127.0.0.1:{free_port()}"
    upstream = f"http://{address}"
    url = upstream
    if NGINX:
        public = f"127.0.0.1:{free_port()}"
        url = f"http://{public}"
        locations = (
            (ROOT / "deploy/nginx/cfbrouter.conf")
            .read_text()
            .replace("127.0.0.1:8080", address)
        )
        conf = root / "nginx.conf"
        conf.write_text(f"""daemon off;
error_log stderr;
pid {root}/nginx.pid;
events {{}}
http {{
    access_log off;
    client_body_temp_path {root}/requests;
    proxy_temp_path {root}/responses;
    server {{
        listen {public};
        {locations}
    }}
}}""")
        start(stack, NGINX, "-e", "stderr", "-p", str(root), "-c", str(conf))
    config = config.replace("127.0.0.1:8080", address).replace(
        "https://llm.example.org", url
    )
    (root / "config").write_text(config)
    backend = [BIN / "cfbrouter", "--config", root / "config"]
    if LOCAL:
        plain = config.split("password_hash =", 1)[0] + f'password = "{PASSWORD}"\n'
        (root / "plain-config").write_text(plain)
        run(BIN / "cfbrouter", "--config", root / "plain-config", "check")
    run(*backend, "check")
    config = f'''server_url = "{url}"
state_dir = "{root}/state"
idle_policy = "dedicated"
max_parallelism = 2
cpu_limit_percent = 100.0
sample_window_seconds = 1
'''
    for model, op in (("chat", "chat.completions"), ("embed", "embeddings")):
        port = free_port()
        config += f'''
[[profiles]]
id = "{model}"
model = "{model}"
operation = "{op}"
streaming = {str(op == "chat.completions").lower()}
resource_group = "{model}"
requires_gpu = false
command = "{sys.executable}"
args = {json.dumps([str(ROOT / "tests/engine.py"), str(port)])}
base_url = "http://127.0.0.1:{port}"
readiness_path = "/health"
'''
    (root / "agent").write_text(config)
    return url, upstream, backend, [BIN / "cfbrouter-agent", "--config", root / "agent"]


def admin_login(url):
    with httpx.Client(base_url=url, follow_redirects=True) as admin:
        assert admin.get("/admin/", follow_redirects=False).status_code in (
            302,
            303,
        )
        assert admin.get("/api/admin/v1/overview").status_code == 401
        page = admin.get("/auth/login")
        if LOCAL:
            assert 'name="password"' in page.text
            assert "/auth/design.css" in page.text
            assert ".cf-button" in admin.get("/auth/design.css").raise_for_status().text
            assert admin.get("/auth/fonts/Manrope.woff2").content.startswith(b"wOF2")
            assert admin.get("/admin/index.html").status_code == 401
            assert (
                admin.post("/auth/login", data={"password": PASSWORD}).status_code
                == 403
            )
            headers = {"Origin": url}
            assert (
                admin.post(
                    "/auth/login", data={"password": "wrong"}, headers=headers
                ).status_code
                == 401
            )
            page = admin.post(
                "/auth/login", data={"password": PASSWORD}, headers=headers
            )
        assert page.status_code == 200 and "/admin/assets/" in page.text, (
            page.status_code
        )
        assert admin.get("/_internal/admin-session").status_code == (
            404 if NGINX else 204
        )
        assert admin.post("/api/admin/v1/invitations", json={}).status_code == 403
        admin.headers.update(
            {"Origin": url, "X-CSRF-Token": admin.cookies["cfbrouter_csrf"]}
        )
        invitation = (
            admin.post("/api/admin/v1/invitations", json={}).raise_for_status().json()
        )
        token = (
            admin.post(
                "/api/admin/v1/tokens",
                json=dict(
                    app_id="test",
                    scopes=SCOPES,
                    models=["chat", "embed"],
                    inboxes=["out", "other", "temporal"],
                ),
            )
            .raise_for_status()
            .json()["token"]
        )
        assert token.startswith("sk-cfbrouter-v1-")
        assert token not in admin.get("/api/admin/v1/tokens").raise_for_status().text
        assert admin.post("/auth/logout").status_code == 204
        assert admin.get("/api/admin/v1/overview").status_code == 401
        return token, invitation["invitation"]


def job(seconds=120, inbox="other"):
    return Job(
        uuid4(),
        uuid4(),
        "chat.completions",
        CHAT,
        datetime.now(timezone.utc) + timedelta(seconds=seconds),
        inbox,
    )


async def test(stack, root):
    url, upstream, backend, agent = setup(stack, root)
    server = serve(stack, backend, upstream)
    key, invitation = admin_login(url)
    print("Admin login, SPA, CSRF, tokens, invitation OK", flush=True)
    sdk = dict(base_url=url, api_key=key)
    payload = dict(
        CHAT,
        tools=[{"type": "function", "function": {"name": "weather"}}],
        response_format={"type": "json_object"},
        vendor_option={"raw": True},
    )
    request = replace(job(inbox="out"), payload=payload)
    async with AsyncClient(**sdk) as client:
        assert (await client.submit(request)).status == "accepted"
        assert (await client.submit(request)).request_id == request.request_id
        try:
            await client.submit(replace(request, payload=CHAT))
        except ConflictError:
            pass
        else:
            raise AssertionError("different request with duplicate ID was accepted")
        response = httpx.post(
            url + "/v1/chat/completions",
            json=CHAT,
            headers={"Authorization": f"Bearer {key}"},
        )
        assert response.status_code == 503
        cancelled = await client.submit(job())
        assert (await client.cancel(cancelled.request_id)).status == "cancelled"
        late = await client.submit(job(seconds=1))
        assert (await client.result(late.request_id, timeout=5)).status == "expired"
        assert (await client.status(request.request_id)).status == "queued"
    stop(server)
    serve(stack, backend, upstream)
    print("No host, deadline, cancellation, admission and restart OK", flush=True)
    secret = root / "invite"
    secret.write_text(invitation)
    secret.chmod(0o600)
    settings = [*agent, "settings", "--json"]
    original = json.loads(run(*settings))
    assert original["profiles"][0]["command"]
    bad = {**original, "gpu_limit_percent": 101}
    rejected = subprocess.run(
        [*settings, "--save"],
        input=json.dumps(bad),
        text=True,
        capture_output=True,
        timeout=5,
    )
    assert rejected.returncode and "limits" in rejected.stderr
    changed = {**original, "name": "Test desktop"}
    for mode in ("--check", "--save"):
        subprocess.run(
            [*settings, mode],
            input=json.dumps(changed),
            text=True,
            check=True,
            timeout=5,
        )
        assert json.loads(run(*settings)) == (
            original if mode == "--check" else changed
        )
    run(*agent, "login", "--non-interactive", "--enrollment-file", secret)
    assert (
        httpx.post(
            url + "/v1/agent/enrollment", json={"invitation": invitation}
        ).status_code
        == 403
    )
    device = root / "device"
    device.write_text(f'state_dir = "{root}/device-state"')
    args = [agent[0], "--config", device, "login", "--server", url, "--json"]
    if LOCAL:
        process = subprocess.Popen(args, stdout=subprocess.PIPE, text=True)
        stack.callback(stop, process)
        flow = json.loads(process.stdout.readline())
        assert "credential" not in flow and "poll_token" not in flow
        page = httpx.get(flow["verification_uri_complete"]).raise_for_status()
        assert flow["user_code"] in page.text
        form = dict(user_code=flow["user_code"], password=PASSWORD)
        approve = url + "/auth/device"
        assert httpx.post(approve, data=form).status_code == 403
        headers = {"Origin": url}
        assert (
            httpx.post(
                approve, data=dict(form, password="wrong"), headers=headers
            ).status_code
            == 401
        )
        result = httpx.post(approve, data=form, headers=headers).raise_for_status()
        assert "credential" not in result.text
        assert httpx.post(approve, data=form, headers=headers).status_code >= 400
        assert process.wait(12) == 0
    else:
        code = run(*args)
        assert json.loads(code)["user_code"] == "TEST-CODE" and "credential" not in code
    print("Device flow and one-time enrollment OK", flush=True)
    daemon = start(stack, *agent, "run", "--headless", "--non-interactive")
    async with AsyncClient(**sdk) as client:
        result = await client.result(request.request_id, timeout=30)
        assert result.status == "succeeded", result.error
        assert result.response["echo"] == payload
        delivery = await client.receive("out", wait=8)
        assert delivery and delivery.result == result
        await delivery.ack()
        assert (
            httpx.post(
                url + "/v1/inboxes/out/ack",
                json={"delivery_id": str(delivery.delivery_id)},
                headers={"Authorization": f"Bearer {key}"},
            ).status_code
            == 204
        )
        assert await client.receive("out", wait=0) is None
        assert await client.result(request.request_id) == result
        assert (await client.status(request.request_id)).attempts == 1
        print(
            "Python SDK, Rust agent, tools, structured output, inbox and ACK OK",
            flush=True,
        )
        async with AsyncOpenAI(
            api_key=key, base_url=url + "/v1", max_retries=0
        ) as direct:
            chat = await direct.chat.completions.create(**CHAT)
            assert chat.choices[0].message.content == "ok"
            stream = await direct.chat.completions.create(**CHAT, stream=True)
            assert (
                "".join([v.choices[0].delta.content async for v in stream])
                == "hello world"
            )
            vectors = await direct.embeddings.create(
                input="hi", model="embed", encoding_format="float"
            )
            assert vectors.data[0].embedding == [0.25, 0.75]
        async with create_async_openai(
            client, reply_to="other", result_timeout=15
        ) as adapter:
            chat = await adapter.chat.completions.create(**CHAT)
            assert chat.choices[0].message.content == "ok"
        queued = replace(
            job(), operation="embeddings", payload={"model": "embed", "input": "hi"}
        )
        await client.submit(queued)
        assert (
            await client.result(queued.request_id, timeout=10)
        ).status == "succeeded"
        print("OpenAI chat, SSE and embeddings in both modes OK", flush=True)
        if os.getenv("CFBROUTER_TEST_ADAPTERS"):
            from integrations import check_adapters

            port = container(
                stack,
                "temporalio/temporal:latest",
                7233,
                command=["server", "start-dev", "--ip", "0.0.0.0", "--headless"],
            )
            await check_adapters(client, job(inbox="temporal"), port)
        slow = replace(
            job(), payload=dict(CHAT, messages=[{"role": "user", "content": "slow"}])
        )
        await client.submit(slow)
        for _ in range(100):
            if (await client.status(slow.request_id)).status == "running":
                break
            await asyncio.sleep(0.1)
        else:
            raise AssertionError("agent failed to start slow request")
        def direct_chat():
            return httpx.post(
                url + "/v1/chat/completions",
                json=CHAT,
                headers={"Authorization": f"Bearer {key}"},
            ).status_code

        assert direct_chat() == 200
        assert (await client.status(slow.request_id)).status == "running"
        second = replace(job(), payload=slow.payload)
        await client.submit(second)
        for _ in range(50):
            if (await client.status(second.request_id)).status == "running":
                break
            await asyncio.sleep(0.1)
        else:
            raise AssertionError("parallel job did not start")
        assert direct_chat() == 503
        assert (await client.cancel(second.request_id)).status == "cancelled"
        for _ in range(25):
            if direct_chat() == 200:
                break
            await asyncio.sleep(0.1)
        else:
            raise AssertionError("cancelled job did not release its slot")
        assert (await client.status(slow.request_id)).status == "running"
        print("Parallel direct and queued jobs, capacity and cancellation OK", flush=True)
        run(*agent, "stop-now")
        assert daemon.wait(8) == 0
        assert json.loads(run(*agent, "status", "--json"))["paused"]
        assert (await client.status(slow.request_id)).status != "succeeded"
        run(*agent, "resume")
        resumed = start(stack, *agent, "run", "--headless", "--non-interactive")
        assert (await client.result(slow.request_id, timeout=50)).status == "succeeded"
        assert (await client.status(slow.request_id)).attempts >= 2
        resumed.terminate()
        assert resumed.wait(6) == 0
        status = json.loads(run(*agent, "status", "--json"))
        assert not status["running"] and status["agent_id"]
        run(*agent, "logout")
        assert json.loads(run(*agent, "status", "--json"))["agent_id"] is None
        print(
            "Busy agent, immediate interruption, resume, retry and SIGTERM OK",
            flush=True,
        )


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as work, ExitStack() as stack:
        asyncio.run(test(stack, Path(work)))
