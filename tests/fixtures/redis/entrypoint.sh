#!/bin/sh
# Entrypoint of kerno-redis and kerno-redis8 (K90): start the server through
# the image's own entrypoint (it drops root and, on Redis 8, loads the bundled
# modules), seed it, then wait on it. The health check reads the marker key the
# seed writes last.
set -eu
if command -v valkey-server >/dev/null; then server=valkey-server cli=valkey-cli; else server=redis-server cli=redis-cli; fi
docker-entrypoint.sh "$server" /kerno-redis/server.conf &
pid=$!
trap 'kill -TERM "$pid" 2>/dev/null || true' TERM INT
until "$cli" --user kerno --pass kerno_test_pw --no-auth-warning ping 2>/dev/null | grep -q PONG; do
  sleep 0.2
done
sh /kerno-redis/seed.sh
# The first wait returns when a signal arrives; the second waits for the exit.
wait "$pid" || true
wait "$pid" 2>/dev/null || true
