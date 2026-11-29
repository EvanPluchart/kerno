#!/bin/sh
# Entrypoint of kerno-redis (K90): start Valkey through the image's own
# entrypoint (it drops root), seed it, then wait on it. The health check reads
# the marker key the seed writes last.
set -eu
docker-entrypoint.sh valkey-server /kerno-redis/valkey.conf &
pid=$!
trap 'kill -TERM "$pid" 2>/dev/null || true' TERM INT
until valkey-cli --user kerno --pass kerno_test_pw --no-auth-warning ping 2>/dev/null | grep -q PONG; do
  sleep 0.2
done
sh /kerno-redis/seed.sh
# The first wait returns when a signal arrives; the second waits for the exit.
wait "$pid" || true
wait "$pid" 2>/dev/null || true
