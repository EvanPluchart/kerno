#!/bin/sh
# Seed kerno-redis / kerno-redis8 (K90) from seed.valkey, and on Redis from
# seed-redis8.redis too (keys of the modules Redis 8 bundles), then write the
# marker key kerno:seed_done that the health check and the tests read. Run by
# entrypoint.sh at each start, and again in place with
#   docker exec kerno-redis sh /kerno-redis/seed.sh
# The CLI goes on after a refused command and exits 0, so its replies are
# read: an error reply (an upper-case code and a message, "ERR unknown
# command …") fails the seed.
set -eu
if command -v valkey-cli >/dev/null; then
  cli=valkey-cli files=/kerno-redis/seed.valkey
else
  cli=redis-cli files="/kerno-redis/seed.valkey /kerno-redis/seed-redis8.redis"
fi
out=$(
  {
    for f in $files; do grep -v -e '^#' -e '^$' "$f"; done
    printf 'SELECT 0\nSET kerno:seed_done 1\n'
  } | "$cli" --user kerno --pass kerno_test_pw --no-auth-warning
)
if printf '%s\n' "$out" | grep -E '^[A-Z]+ '; then
  echo "kerno-redis: the seed failed" >&2
  exit 1
fi
echo "kerno-redis: seeded ($cli)"
