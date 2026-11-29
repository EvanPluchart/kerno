#!/usr/bin/env bash
# Manage the kerno-* test containers.
#   scripts/test-env.sh up [--legacy] [--mssql] [--oracle] [--redis]  generate test certificates/keys,
#                                      start, wait until seeded;
#                                      --legacy adds the MySQL 5.1-5.7 servers (K22) and
#                                      the PostgreSQL 9.1, 9.2, 9.6 and 12 servers (K84);
#                                      --mssql adds SQL Server 2022 (kerno-mssql, K88), seeded here;
#                                      --oracle adds Oracle AI Database Free (kerno-oracle, K89);
#                                      --redis adds Valkey and Redis 8 (kerno-redis, kerno-redis8, K90)
#   scripts/test-env.sh down    stop and remove the containers (data volumes are kept)
#   scripts/test-env.sh reset   down, and delete the data volumes (forces a re-seed)
#   scripts/test-env.sh status  show the containers
#   scripts/test-env.sh generate  only generate the test certificates and keys (Windows runner, K68)
set -euo pipefail
cd "$(dirname "$0")/.."

GEN=tests/fixtures/generated

generate() {
  mkdir -p "$GEN/tls" "$GEN/ssh"
  if [ ! -f "$GEN/tls/ca.crt" ]; then
    echo "Generating test TLS certificates in $GEN/tls"
    (
      cd "$GEN/tls"
      openssl req -x509 -newkey rsa:2048 -nodes -days 3650 -subj "/CN=Kerno Test CA" \
        -keyout ca.key -out ca.crt 2>/dev/null
      cat > server.cnf <<CNF
[req]
distinguished_name = dn
req_extensions = ext
prompt = no
[dn]
CN = localhost
[ext]
subjectAltName = DNS:localhost,DNS:kerno-postgres,DNS:postgres,IP:127.0.0.1
CNF
      openssl req -newkey rsa:2048 -nodes -keyout server.key -out server.csr -config server.cnf 2>/dev/null
      openssl x509 -req -in server.csr -CA ca.crt -CAkey ca.key -CAcreateserial -days 3650 \
        -extfile server.cnf -extensions ext -out server.crt 2>/dev/null
      # Client certificate for the kerno_cert role (certificate authentication).
      # With an extension, so that every OpenSSL writes an X.509 v3
      # certificate (before 3.2 it wrote v1 without one, which rustls refuses).
      printf 'basicConstraints = CA:FALSE\nextendedKeyUsage = clientAuth\n' > client.ext
      openssl req -newkey rsa:2048 -nodes -keyout client.key -out client.csr -subj "/CN=kerno_cert" 2>/dev/null
      openssl x509 -req -in client.csr -CA ca.crt -CAkey ca.key -CAcreateserial -days 3650 \
        -extfile client.ext -out client.crt 2>/dev/null
      # A second CA that signed nothing: verify-ca against it must fail.
      openssl req -x509 -newkey rsa:2048 -nodes -days 3650 -subj "/CN=Kerno Wrong CA" \
        -keyout wrong-ca.key -out wrong-ca.crt 2>/dev/null
      rm -f ./*.csr ./*.srl server.cnf client.ext
      chmod 644 ./*.crt && chmod 600 ./*.key && chmod 644 server.key
    )
  fi
  # The legacy MySQL servers (yaSSL) read only the traditional RSA key form.
  if [ ! -f "$GEN/tls/server-legacy.key" ]; then
    openssl rsa -in "$GEN/tls/server.key" -traditional -out "$GEN/tls/server-legacy.key" 2>/dev/null
    chmod 644 "$GEN/tls/server-legacy.key"
  fi
  if [ ! -f "$GEN/ssh/id_ed25519" ]; then
    echo "Generating test SSH keys in $GEN/ssh"
    ssh-keygen -q -t ed25519 -N "" -C kerno-test -f "$GEN/ssh/id_ed25519"
    ssh-keygen -q -t ed25519 -N "kerno_key_passphrase" -C kerno-test-encrypted -f "$GEN/ssh/id_ed25519_enc"
    ssh-keygen -q -t rsa -b 3072 -N "" -C kerno-test-rsa -f "$GEN/ssh/id_rsa"
    cat "$GEN/ssh/id_ed25519.pub" "$GEN/ssh/id_ed25519_enc.pub" "$GEN/ssh/id_rsa.pub" > "$GEN/ssh/authorized_keys"
  fi
}

case "${1:-}" in
  up)
    generate
    profile=()
    mssql=0
    for opt in "${@:2}"; do
      case "$opt" in
        --legacy) profile+=(--profile legacy) ;;
        --mssql) profile+=(--profile mssql); mssql=1 ;;
        --oracle) profile+=(--profile oracle) ;;
        --redis) profile+=(--profile redis) ;;
        *) echo "unknown option: $opt" >&2; exit 2 ;;
      esac
    done
    nice -n 10 docker compose ${profile[@]+"${profile[@]}"} up -d --build --wait --wait-timeout 900
    if [ "$mssql" = 1 ]; then
      # The image has no seed folder: its sqlcmd runs the fixture, each file
      # idempotent, as sa (-I: quoted identifiers on, as the drivers have).
      echo "Seeding kerno-mssql"
      docker exec kerno-mssql sh -c 'for f in /kerno-fixtures/*.sql; do
        /opt/mssql-tools18/bin/sqlcmd -C -I -b -S localhost -U sa -P "$MSSQL_SA_PASSWORD" -i "$f" || exit 1
      done'
    fi
    docker compose ${profile[@]+"${profile[@]}"} ps
    ;;
  # The optional profiles are named so that their containers go too.
  down)
    docker compose --profile legacy --profile mssql --profile oracle --profile redis down
    ;;
  reset)
    docker compose --profile legacy --profile mssql --profile oracle --profile redis down -v
    ;;
  status)
    docker compose --profile legacy --profile mssql --profile oracle --profile redis ps
    ;;
  generate)
    generate
    ;;
  *)
    sed -n '2,13p' "$0" | sed 's/^# \{0,1\}//'
    exit 2
    ;;
esac
