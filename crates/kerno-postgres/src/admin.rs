//! Administrative views (plain queries shown in the results grid) and
//! signalling other sessions.

use kerno_core::{AdminView, DbError, Error, Result};

use crate::capabilities::Capabilities;
use crate::session::PgSession;

/// Schemas that hold the user's objects.
const USER_SCHEMAS: &str = "n.nspname !~ '^pg_' AND n.nspname <> 'information_schema'";

/// The query of `view` on a server with `caps`, `None` when the release has
/// no such list (lock waits before 9.6). What a release lacks is left out
/// of a list, or computed the way that release can (K84).
pub(crate) fn query(view: AdminView, caps: &Capabilities) -> Option<String> {
    Some(match view {
        // Column 0 is the id cancel_session/terminate_session accept.
        AdminView::Sessions => {
            // Before 9.2: `procpid`, `current_query` (which says `<IDLE>`
            // for an idle session) and no `state`; before 9.6 a `waiting`
            // flag; before 10 every row is a client's.
            let (pid, state, query) = if caps.activity_state() {
                ("a.pid", "a.state", "a.query")
            } else {
                (
                    "a.procpid",
                    "CASE WHEN a.current_query = '<IDLE>' THEN 'idle' \
                     WHEN a.current_query = '<IDLE> in transaction' THEN 'idle in transaction' \
                     ELSE 'active' END",
                    "a.current_query",
                )
            };
            let waiting = if caps.wait_events() {
                "CASE WHEN a.wait_event IS NOT NULL THEN a.wait_event_type || ': ' || a.wait_event END"
            } else {
                "CASE WHEN a.waiting THEN 'Lock' END"
            };
            let clients = if caps.backend_type() {
                "a.backend_type = 'client backend'"
            } else {
                "true"
            };
            format!(
                "\
SELECT {pid} AS pid,
       a.usename AS \"user\",
       a.datname AS database,
       a.application_name AS application,
       COALESCE(a.client_hostname, host(a.client_addr)) AS client,
       {state} AS state,
       {waiting} AS waiting_on,
       a.backend_start AS connected_at,
       a.xact_start AS transaction_start,
       a.query_start,
       {pid} = pg_catalog.pg_backend_pid() AS this_session,
       {query} AS query
FROM pg_catalog.pg_stat_activity a
WHERE {clients}
ORDER BY ({state}) = 'active' DESC, a.query_start DESC NULLS LAST"
            )
        }
        AdminView::Roles => format!(
            "\
SELECT r.rolname AS role,
       r.rolcanlogin AS can_login,
       r.rolsuper AS superuser,
       r.rolcreatedb AS create_database,
       r.rolcreaterole AS create_role,
       r.rolreplication AS replication,
{}       NULLIF(r.rolconnlimit, -1) AS connection_limit,
       r.rolvaliduntil AS valid_until,
       (SELECT string_agg(g.rolname, ', ' ORDER BY g.rolname)
        FROM pg_catalog.pg_auth_members m
        JOIN pg_catalog.pg_roles g ON g.oid = m.roleid
        WHERE m.member = r.oid) AS member_of,
       pg_catalog.shobj_description(r.oid, 'pg_authid') AS comment
FROM pg_catalog.pg_roles r
WHERE r.rolname !~ '^pg_'
ORDER BY r.rolname",
            // Row-level security came with 9.5: no column before.
            if caps.row_security() {
                "       r.rolbypassrls AS bypass_rls,\n"
            } else {
                ""
            }
        ),
        // Explicit grants only: an object whose ACL is NULL still has its
        // default privileges (everything for the owner). Each ACL is
        // exploded in a subquery's select list: a function in FROM may read
        // the row beside it only from 9.3 (LATERAL).
        AdminView::Grants => format!(
            "\
SELECT COALESCE(grantee.rolname, 'PUBLIC') AS grantee,
       x.kind,
       x.schema,
       x.object,
       string_agg(x.privilege, ', ' ORDER BY x.privilege) AS privileges,
       bool_or(x.grantable) AS with_grant_option,
       grantor.rolname AS granted_by
FROM (
    SELECT kind, schema, object, (a).grantee, (a).grantor,
           (a).privilege_type AS privilege, (a).is_grantable AS grantable
    FROM (
        SELECT 'database'::text AS kind, NULL::name AS schema, d.datname::text AS object,
               aclexplode(d.datacl) AS a
        FROM pg_catalog.pg_database d
        WHERE NOT d.datistemplate
        UNION ALL
        SELECT 'schema', n.nspname, NULL, aclexplode(n.nspacl)
        FROM pg_catalog.pg_namespace n
        WHERE {USER_SCHEMAS}
        UNION ALL
        SELECT CASE c.relkind WHEN 'S' THEN 'sequence' WHEN 'v' THEN 'view'
                              WHEN 'm' THEN 'materialized view' ELSE 'table' END,
               n.nspname, c.relname::text, aclexplode(c.relacl)
        FROM pg_catalog.pg_class c
        JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
        WHERE c.relkind IN ('r', 'p', 'f', 'v', 'm', 'S') AND {USER_SCHEMAS}
        UNION ALL
        SELECT 'routine', n.nspname,
               p.proname || '(' || pg_catalog.pg_get_function_identity_arguments(p.oid) || ')',
               aclexplode(p.proacl)
        FROM pg_catalog.pg_proc p
        JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace
        WHERE {USER_SCHEMAS}
    ) acl
) x
LEFT JOIN pg_catalog.pg_roles grantee ON grantee.oid = x.grantee
LEFT JOIN pg_catalog.pg_roles grantor ON grantor.oid = x.grantor
GROUP BY grantee.rolname, x.kind, x.schema, x.object, grantor.rolname
ORDER BY 1, 2, 3, 4"
        ),
        // The size of each row is read in a subquery, not a LATERAL (9.3).
        AdminView::DatabaseSizes => "\
SELECT s.datname AS database,
       pg_catalog.pg_get_userbyid(s.datdba) AS owner,
       pg_catalog.pg_encoding_to_char(s.encoding) AS encoding,
       s.bytes AS size_bytes,
       pg_catalog.pg_size_pretty(s.bytes) AS size
FROM (
    SELECT d.datname, d.datdba, d.encoding,
           CASE WHEN d.datallowconn AND pg_catalog.has_database_privilege(d.oid, 'CONNECT')
                THEN pg_catalog.pg_database_size(d.oid) END AS bytes
    FROM pg_catalog.pg_database d
    WHERE NOT d.datistemplate
) s
ORDER BY s.bytes DESC NULLS LAST, s.datname"
            .to_string(),
        AdminView::TableSizes => format!(
            "\
SELECT s.schema,
       s.relname AS \"table\",
       s.estimated_rows,
       pg_catalog.pg_table_size(s.oid) AS table_bytes,
       pg_catalog.pg_indexes_size(s.oid) AS index_bytes,
       s.total_bytes,
       pg_catalog.pg_size_pretty(s.total_bytes) AS total
FROM (
    SELECT n.nspname AS schema, c.relname, c.oid,
           CASE WHEN c.reltuples >= 0 THEN c.reltuples::bigint END AS estimated_rows,
           pg_catalog.pg_total_relation_size(c.oid) AS total_bytes
    FROM pg_catalog.pg_class c
    JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
    WHERE c.relkind IN ('r', 'm') AND {USER_SCHEMAS}
) s
-- A table dropped while the list is read has no size (NULL): it is gone.
WHERE s.total_bytes IS NOT NULL
ORDER BY 6 DESC, 1, 2"
        ),
        AdminView::Settings => format!(
            "\
SELECT s.name, s.setting AS value, s.unit, s.category, s.short_desc AS description,
       s.source, s.boot_val AS default_value{}
FROM pg_catalog.pg_settings s
ORDER BY s.category, s.name",
            // 9.5.
            if caps.pending_restart() {
                ", s.pending_restart"
            } else {
                ""
            }
        ),
        // pg_blocking_pids() names the sessions in a waiting one's way, for
        // row locks too (the waiter waits on the holder's transaction id).
        // The lock it waits for is its one ungranted row of pg_locks.
        // Without pg_read_all_stats the statements of other users' sessions
        // read "<insufficient privilege>". pg_blocking_pids() came with 9.6,
        // when the lock started waiting (waitstart) with 14.
        AdminView::Locks if !caps.wait_events() => return None,
        AdminView::Locks => format!(
            "\
SELECT w.pid AS waiting_id,
       w.usename AS waiting_user,
       w.datname AS database,
       {} AS waited,
       l.mode AS lock_mode,
       CASE l.locktype
            WHEN 'relation' THEN l.relation::regclass::text
            WHEN 'tuple' THEN l.relation::regclass::text || ' (row)'
            WHEN 'transactionid' THEN 'a row, held by transaction ' || l.transactionid
            ELSE l.locktype
       END AS object,
       w.query AS waiting_query,
       b.pid AS blocking_id,
       b.usename AS blocking_user,
       b.state AS blocking_state,
       b.query AS blocking_query
FROM pg_catalog.pg_stat_activity w
CROSS JOIN LATERAL unnest(pg_catalog.pg_blocking_pids(w.pid)) AS blocker(pid)
LEFT JOIN pg_catalog.pg_stat_activity b ON b.pid = blocker.pid
LEFT JOIN LATERAL (
    SELECT * FROM pg_catalog.pg_locks k
    WHERE k.pid = w.pid AND NOT k.granted
    LIMIT 1
) l ON true
WHERE w.wait_event_type = 'Lock'
ORDER BY 4 DESC NULLS LAST, w.pid, b.pid",
            if caps.lock_wait_start() {
                "date_trunc('second', clock_timestamp() - l.waitstart)"
            } else {
                "NULL::interval"
            }
        ),
    })
}

/// Runs the statement `sql` (one of the dialect's signals) for `id`.
pub(crate) async fn signal(session: &PgSession, sql: String, id: &str) -> Result<()> {
    let rows = session.query(&sql).await?;
    // The functions return false when no such backend exists.
    if rows.first().and_then(|row| row.get(0)) == Some("t") {
        Ok(())
    } else {
        Err(Error::Db(Box::new(DbError::message(format!(
            "session {} no longer exists",
            id.trim()
        )))))
    }
}
