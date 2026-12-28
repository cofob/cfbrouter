"""Local OIDC fixture for a single browser and device during integration tests."""

import json
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlencode, urlsplit

import jwt
from cryptography.hazmat.primitives.asymmetric import rsa


class Issuer(ThreadingHTTPServer):
    def __init__(self):
        super().__init__(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server_port}"
        self.key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
        self.nonce = None


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def send_json(self, **body):
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(json.dumps(body).encode())

    def do_GET(self):
        url = urlsplit(self.path)
        base = self.server.url
        if url.path == "/.well-known/openid-configuration":
            self.send_json(
                issuer=base,
                jwks_uri=base + "/keys",
                token_endpoint=base + "/token",
                authorization_endpoint=base + "/authorize",
                device_authorization_endpoint=base + "/device",
                id_token_signing_alg_values_supported=["RS256"],
                response_types_supported=["code"],
                subject_types_supported=["public"],
            )
        elif url.path == "/keys":
            key = json.loads(
                jwt.algorithms.RSAAlgorithm.to_jwk(self.server.key.public_key())
            )
            self.send_json(keys=[dict(key, alg="RS256", use="sig", kid="test")])
        elif url.path == "/authorize":
            query = parse_qs(url.query)
            self.server.nonce = query["nonce"][0]
            assert query["code_challenge_method"] == ["S256"]
            self.send_response(302)
            params = urlencode(dict(code="test-code", state=query["state"][0]))
            self.send_header("Location", query["redirect_uri"][0] + "?" + params)
            self.end_headers()
        else:
            self.send_error(404)

    def do_POST(self):
        params = parse_qs(self.rfile.read(int(self.headers["Content-Length"])).decode())
        if self.path == "/device":
            self.server.device_nonce = params["nonce"][0]
            self.send_json(
                device_code="test-device",
                user_code="TEST-CODE",
                verification_uri=self.server.url + "/verify",
                interval=1,
                expires_in=60,
            )
            return
        if self.path != "/token":
            self.send_error(404)
            return
        now = int(time.time())
        web = "code" in params
        claims = dict(
            iss=self.server.url,
            sub="test-user",
            iat=now,
            exp=now + 120,
            aud="cfbrouter-admin-web" if web else "cfbrouter-device",
            groups=["cfbrouter-admin", "cfbrouter-enroll"],
        )
        if web:
            assert params.get("code_verifier")
            claims["nonce"] = self.server.nonce
        else:
            claims["nonce"] = self.server.device_nonce
        token = jwt.encode(
            claims, self.server.key, algorithm="RS256", headers={"kid": "test"}
        )
        self.send_json(
            access_token="test-access",
            id_token=token,
            token_type="Bearer",
            expires_in=120,
        )
