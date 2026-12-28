"""Small loopback OpenAI fixture. The real agent starts and stops this process."""

import json
import sys
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


class Engine(BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200 if self.path == "/health" else 404)
        self.end_headers()

    def do_POST(self):
        payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if self.path == "/v1/embeddings":
            self.send_json(
                {
                    "object": "list",
                    "model": payload["model"],
                    "data": [
                        {"object": "embedding", "index": 0, "embedding": [0.25, 0.75]}
                    ],
                    "usage": {"prompt_tokens": 1, "total_tokens": 1},
                }
            )
            return
        if self.path != "/v1/chat/completions":
            self.send_error(404)
            return
        common = dict(
            id="chatcmpl-test", model=payload["model"], created=int(time.time())
        )
        if payload.get("stream"):
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            for word in ("hello", " world"):
                chunk = dict(
                    common,
                    object="chat.completion.chunk",
                    choices=[
                        {"index": 0, "delta": {"content": word}, "finish_reason": None}
                    ],
                )
                self.wfile.write(f"data: {json.dumps(chunk)}\n\n".encode())
                self.wfile.flush()
                time.sleep(0.1)
            self.wfile.write(b"data: [DONE]\n\n")
            return
        if payload["messages"][-1]["content"] == "slow":
            time.sleep(5)
        self.send_json(
            dict(
                common,
                object="chat.completion",
                echo=payload,
                choices=[
                    {
                        "index": 0,
                        "message": {"role": "assistant", "content": "ok"},
                        "finish_reason": "stop",
                    }
                ],
            )
        )

    def send_json(self, value):
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(json.dumps(value).encode())


if __name__ == "__main__":
    ThreadingHTTPServer(("127.0.0.1", int(sys.argv[1])), Engine).serve_forever()
