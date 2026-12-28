"""Reject invalid or mismatched tags before any build or publication."""

import json
import os
from pathlib import Path
import re
import tomllib

tag = os.environ["GITHUB_REF_NAME"]
match = re.fullmatch(r"v(\d+\.\d+\.\d+)(-rc\.[1-9]\d*)?", tag)
if not match:
    raise SystemExit("Expected vX.Y.Z or vX.Y.Z-rc.N")

for file, table in (
    ("Cargo.toml", "workspace"),
    ("desktop/Cargo.toml", "package"),
    ("python/cfbrouter/pyproject.toml", "project"),
    ("web/admin/package.json", None),
):
    text = Path(file).read_text()
    data = tomllib.loads(text)[table] if table else json.loads(text)
    version = data.get("package", data)["version"]
    if version != match[1]:
        raise SystemExit(f"{file} version {version} does not match {tag}")

with open(os.environ["GITHUB_OUTPUT"], "a") as out:
    print(f"version={tag[1:]}", file=out)
    print(f"rc={'true' if match[2] else 'false'}", file=out)
