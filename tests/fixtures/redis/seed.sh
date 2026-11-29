#!/bin/sh
# Seed kerno-redis (K90) from seed.valkey. Run by entrypoint.sh at each start,
# and again in place with: docker exec kerno-redis sh /kerno-redis/seed.sh
# valkey-cli goes on after a refused command and exits 0, so its replies are
# read: an error reply (an upper-case code and a message, "ERR unknown
# command …") fails the seed.
set -eu
out=$(grep -v -e '^#' -e '^$' /kerno-redis/seed.valkey \
  | valkey-cli --user kerno --pass kerno_test_pw --no-auth-warning)
if printf '%s\n' "$out" | grep -E '^[A-Z]+ '; then
  echo "kerno-redis: the seed failed" >&2
  exit 1
fi
echo "kerno-redis: seeded"
