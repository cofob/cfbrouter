"""Run a real client, server and agent against a loopback Ollama fixture."""

import asyncio
import json
import tempfile
import threading
from contextlib import ExitStack
from dataclasses import replace
from http.server import ThreadingHTTPServer
from pathlib import Path

from cfbrouter import AsyncClient
from e2e import CHAT, LOCAL, admin_login, job, run, serve, setup, start, stop
from engine import Engine
from openai import AsyncOpenAI


class Ollama(Engine):
    """Reuse the OpenAI fixture for inference. Track model ownership separately."""

    def do_GET(self):
        if self.path in ("/api/ps", "/api/tags"):
            names = self.server.loaded if self.path == "/api/ps" else ["chat", "embed"]
            self.send_json(
                {
                    "models": [
                        {"name": f"{m}:latest", "model": f"{m}:latest"} for m in names
                    ]
                }
            )
        elif self.path == "/":
            self.send_response(200)
            self.end_headers()
            self.wfile.write(b"Ollama is running")
        else:
            super().do_GET()

    def do_POST(self):
        if self.path not in ("/api/generate", "/api/embed"):
            super().do_POST()
            return
        payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        name = payload["model"].removesuffix(":latest")
        if (self.path, name) not in (
            ("/api/generate", "chat"),
            ("/api/embed", "embed"),
        ):
            self.send_error(400)
            return
        if payload["keep_alive"] in (0, "0", "0s"):
            self.server.loaded.remove(name)
            self.server.unloads.append(name)
        else:
            assert payload["keep_alive"] == "34s"
            self.server.loaded.add(name)
            self.server.loads.append(name)
        self.send_json({"done": True, "model": name, "embeddings": []})


def write_agent(root, url, ollama):
    config = f'''server_url = "{url}"
state_dir = "{root}/state"
idle_policy = "dedicated"
cpu_limit_percent = 100.0
sample_window_seconds = 1
'''
    for model, op in (("chat", "chat.completions"), ("embed", "embeddings")):
        config += f'''
[[profiles]]
id = "{model}"
provider = "ollama"
model = "{model}"
operation = "{op}"
streaming = {str(model == "chat").lower()}
resource_group = "{model}"
requires_gpu = false
base_url = "{ollama}"
unload_after_seconds = 4
'''
    (root / "agent").write_text(config)


async def test(stack, root):
    assert LOCAL, "Use CFBROUTER_TEST_LOCAL=1"
    fixture = ThreadingHTTPServer(("127.0.0.1", 0), Ollama)
    fixture.loaded = {"other"}
    fixture.loads = []
    fixture.unloads = []
    threading.Thread(target=fixture.serve_forever, daemon=True).start()
    stack.callback(fixture.server_close)
    stack.callback(fixture.shutdown)
    url, upstream, backend, agent = setup(stack, root)
    write_agent(root, url, f"http://127.0.0.1:{fixture.server_port}")
    serve(stack, backend, upstream)
    key, invitation = admin_login(url)
    secret = root / "invite"
    secret.write_text(invitation)
    secret.chmod(0o600)
    run(*agent, "login", "--non-interactive", "--enrollment-file", secret)
    daemon = start(stack, *agent, "run", "--headless", "--non-interactive")
    async with AsyncClient(base_url=url, api_key=key) as client:
        for request in (
            job(),
            replace(
                job(), operation="embeddings", payload={"input": "hi", "model": "embed"}
            ),
        ):
            await client.submit(request)
            result = await client.result(request.request_id, timeout=25)
            assert result.status == "succeeded", result.error

    async with AsyncOpenAI(api_key=key, base_url=url + "/v1") as direct:
        stream = await direct.chat.completions.create(**CHAT, stream=True)
        assert (
            "".join([v.choices[0].delta.content async for v in stream]) == "hello world"
        )
        vectors = await direct.embeddings.create(
            input="hi", model="embed", encoding_format="float"
        )
        assert vectors.data[0].embedding == [0.25, 0.75]
        assert fixture.loads == ["chat", "embed"]
        for _ in range(120):
            if fixture.loaded == {"other"}:
                break
            await asyncio.sleep(0.1)
        assert fixture.loaded == {"other"}
        assert sorted(fixture.unloads) == ["chat", "embed"]

        # A separate application already loaded this same model.
        fixture.loaded.add("chat")
        reply = await direct.chat.completions.create(**CHAT)
        assert reply.choices[0].message.content == "ok"
        stop(daemon)
        assert fixture.loaded == {"other", "chat"}
        assert fixture.loads == ["chat", "embed"]
    print("Ollama chat, SSE, embeddings, warm reuse and owned model unload OK")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as work, ExitStack() as stack:
        asyncio.run(test(stack, Path(work)))
