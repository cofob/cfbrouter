#!/usr/bin/env bash
set -euo pipefail

CFBROUTER_TEST_LOCAL=1 python tests/e2e.py &
standalone=$!
CFBROUTER_TEST_LOCAL=1 python tests/providers.py &
providers=$!
CFBROUTER_TEST_NGINX=/usr/sbin/nginx CFBROUTER_TEST_ADAPTERS=1 python tests/e2e.py &
external=$!
status=0
wait "$standalone" || status=1
wait "$providers" || status=1
wait "$external" || status=1
exit "$status"
