#!/bin/sh
# Tests docs/alerts.yaml with the tool of Prometheus.
set -eu
cd "$(dirname "$0")/.."
docker run --rm --network none -v "$PWD/docs:/docs:ro" -w /docs --entrypoint promtool \
	prom/prometheus:v3.17.0@sha256:a6f2ddb4d32d78318cb4b13444db5bc15121785be19b74599ae1067a9a20761c \
	test rules alerts_test.yaml
