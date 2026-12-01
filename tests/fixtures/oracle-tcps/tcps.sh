#!/bin/bash
# kerno-oracle's TCPS listener (K89 O5c, D-178): run by the image's entrypoint at every start
# (/container-entrypoint-startdb.d, after the database is open; the health check waits for it),
# and again in place by `docker exec kerno-oracle /container-entrypoint-startdb.d/tcps.sh`.
#
# A second listener, KERNO_TCPS, with Oracle Net files of its own in $DIR: TCPS on port 2484
# (127.0.0.1:52484 on the host), the services FREEPDB1 and FREE registered statically, and the
# server's auto-login wallet that scripts/test-env.sh made from the test CA
# (tests/fixtures/generated/tls/oracle-wallet, mounted at /kerno-tls; the slim image has no Java,
# so orapki cannot run here). The certificate names DNS:localhost only: a client that dials
# 127.0.0.1 must be refused when it checks the name. The listener does not ask for a client
# certificate. The first listener (plain TCP, 1521) and the database's own files are not touched.
# Ends with a check: KERNO logs in over TCPS to FREEPDB1, or the script fails (and the container
# with it).
set -euo pipefail

DIR=/opt/oracle/kerno-tcps
WALLET=${KERNO_ORACLE_WALLET:-/kerno-tls/oracle-wallet}

mkdir -p "$DIR"
cp "$WALLET/cwallet.sso" "$WALLET/ewallet.p12" "$DIR/"
chmod 600 "$DIR/cwallet.sso" "$DIR/ewallet.p12"

cat > "$DIR/listener.ora" <<EOF
KERNO_TCPS =
  (DESCRIPTION_LIST =
    (DESCRIPTION = (ADDRESS = (PROTOCOL = TCPS)(HOST = 0.0.0.0)(PORT = 2484))))
SID_LIST_KERNO_TCPS =
  (SID_LIST =
    (SID_DESC = (GLOBAL_DBNAME = FREEPDB1)(ORACLE_HOME = $ORACLE_HOME)(SID_NAME = FREE))
    (SID_DESC = (GLOBAL_DBNAME = FREE)(ORACLE_HOME = $ORACLE_HOME)(SID_NAME = FREE)))
WALLET_LOCATION = (SOURCE = (METHOD = FILE)(METHOD_DATA = (DIRECTORY = $DIR)))
SSL_CLIENT_AUTHENTICATION = FALSE
EOF
cat > "$DIR/sqlnet.ora" <<EOF
WALLET_LOCATION = (SOURCE = (METHOD = FILE)(METHOD_DATA = (DIRECTORY = $DIR)))
SSL_CLIENT_AUTHENTICATION = FALSE
EOF

export TNS_ADMIN=$DIR
lsnrctl stop KERNO_TCPS >/dev/null 2>&1 || true
lsnrctl start KERNO_TCPS >/dev/null

# The check, as the tests connect: KERNO, service FREEPDB1, over TCPS, the name checked.
for attempt in 1 2 3 4 5 6 7 8 9 10; do
  seen=$(sqlplus -s -L "kerno/${APP_USER_PASSWORD:-kerno_test_pw}@(DESCRIPTION=(ADDRESS=(PROTOCOL=TCPS)(HOST=localhost)(PORT=2484))(CONNECT_DATA=(SERVICE_NAME=FREEPDB1)))" <<'SQL' || true
set heading off feedback off pagesize 0
SELECT SYS_CONTEXT('USERENV', 'NETWORK_PROTOCOL') || ' ' || SYS_CONTEXT('USERENV', 'CON_NAME') FROM dual;
exit
SQL
)
  if [ "$(echo "$seen" | tr -d '[:space:]')" = "tcpsFREEPDB1" ]; then
    echo "CONTAINER: kerno-oracle's TCPS listener answers on 2484 (FREEPDB1 over tcps)."
    exit 0
  fi
  sleep 2
done
echo "CONTAINER: the TCPS listener did not answer: $seen" >&2
exit 1
