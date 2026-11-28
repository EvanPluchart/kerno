#!/bin/bash
# The legacy PostgreSQL servers (K84): TLS with the generated test
# certificates, as tests/fixtures/postgres/00_tls.sh does, in the form each
# release reads, and one role per older way of signing in. Runs once, at
# first start: as root on the 9.1 image, as postgres on the later ones.
set -e
if [ -f /kerno-tls/server.crt ]; then
  cp /kerno-tls/server.crt /kerno-tls/server.key "$PGDATA/"
  # 9.1 reads root.crt by that name; ssl_ca_file came with 9.2.
  cp /kerno-tls/ca.crt "$PGDATA/root.crt"
  chmod 600 "$PGDATA/server.key"
  if [ "$(id -u)" = 0 ]; then
    chown postgres:postgres "$PGDATA"/server.* "$PGDATA/root.crt"
  fi
  echo "ssl = on" >> "$PGDATA/postgresql.conf"
  if [ "$PG_MAJOR" != 9.1 ]; then
    echo "ssl_ca_file = 'root.crt'" >> "$PGDATA/postgresql.conf"
  fi
fi
# Certificate authentication, a password sent in clear (the "password"
# method) and none at all ("trust"), before the image's md5 line.
{
  echo "hostssl all kerno_cert 0.0.0.0/0 cert"
  echo "host all kerno_plain 0.0.0.0/0 password"
  echo "host all kerno_trust 0.0.0.0/0 trust"
  cat "$PGDATA/pg_hba.conf"
} > "$PGDATA/pg_hba.conf.new"
mv "$PGDATA/pg_hba.conf.new" "$PGDATA/pg_hba.conf"
if [ "$(id -u)" = 0 ]; then
  chown postgres:postgres "$PGDATA/pg_hba.conf"
fi
