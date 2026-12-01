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
  # kerno-oracle's TCPS listener (K89 O5c, D-178): a server certificate for DNS:localhost only
  # (a client dialling 127.0.0.1 must fail the name check), signed by the test CA, in Oracle's
  # auto-login wallet. The slim image has no Java for orapki, so the wallet is written here:
  # ewallet.p12 is a PKCS #12 file; cwallet.sso is Oracle's 77-byte header (magic, version 6,
  # then in hex a DES key and the PKCS #12 password encrypted with it, DES-CBC, zero IV) followed
  # by the same PKCS #12 file. Test files only: the password is the one below.
  if [ ! -f "$GEN/tls/oracle-wallet/cwallet.sso" ]; then
    echo "Generating kerno-oracle's TCPS wallet in $GEN/tls/oracle-wallet"
    (
      mkdir -p "$GEN/tls/oracle-wallet"
      cd "$GEN/tls/oracle-wallet"
      printf '[req]\ndistinguished_name = dn\nreq_extensions = ext\nprompt = no\n[dn]\nCN = localhost\n[ext]\nsubjectAltName = DNS:localhost\n' > server.cnf
      openssl req -newkey rsa:2048 -nodes -keyout server.key -out server.csr -config server.cnf 2>/dev/null
      openssl x509 -req -in server.csr -CA ../ca.crt -CAkey ../ca.key -CAserial server.srl \
        -CAcreateserial -days 3650 -extfile server.cnf -extensions ext -out server.crt 2>/dev/null
      password=KernoTestWallet1
      key=0123456789ABCDEF
      openssl pkcs12 -export -in server.crt -inkey server.key -certfile ../ca.crt \
        -passout "pass:$password" -out ewallet.p12
      # DES needs OpenSSL 3's legacy provider; LibreSSL and OpenSSL 1.1 have it built in.
      des_hex() {
        printf %s "$password" | openssl enc -des-cbc -K "$key" -iv 0000000000000000 "$@" \
          | od -An -v -tx1 | tr -d ' \n' | tr a-f A-F
      }
      secret=$(des_hex -provider legacy -provider default 2>/dev/null) || secret=$(des_hex)
      if [ "${#secret}" -ne 48 ]; then
        echo "openssl could not encrypt with DES-CBC, which Oracle's auto-login wallet needs" >&2
        exit 1
      fi
      { printf '\241\370\116\066\000\000\000\006\000\000\000\101\065'; printf %s "$key$secret"; cat ewallet.p12; } > cwallet.sso
      rm -f server.key server.csr server.cnf server.srl
      chmod 644 cwallet.sso ewallet.p12 server.crt
    ) || echo "WARNING: kerno-oracle's TCPS wallet was not made: its TCPS listener will not start" >&2
  fi
  # A client's wallet as Oracle's Rust driver reads it (D-178): ewallet.pem holding the kerno_cert
  # client certificate and its key encrypted with the wallet password kerno_wallet_pw.
  if [ ! -f "$GEN/tls/oracle-client-wallet/ewallet.pem" ]; then
    mkdir -p "$GEN/tls/oracle-client-wallet"
    if {
      cat "$GEN/tls/client.crt"
      openssl pkcs8 -topk8 -v2 aes-256-cbc -in "$GEN/tls/client.key" -passout pass:kerno_wallet_pw
    } > "$GEN/tls/oracle-client-wallet/ewallet.pem"; then
      chmod 600 "$GEN/tls/oracle-client-wallet/ewallet.pem"
    else
      rm -f "$GEN/tls/oracle-client-wallet/ewallet.pem"
      echo "WARNING: the Oracle client wallet of the tests was not made" >&2
    fi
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
