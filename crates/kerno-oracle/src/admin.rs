//! Oracle's administrative views (K89, part O3, D-161): plain queries the
//! app shows in the results grid, as DBeaver Community's
//! `OracleServerSessionManager` and `OracleLockManager` read them
//! (`V$SESSION`, `V$LOCK`; Apache-2.0). They read Oracle's dynamic views
//! (`V$…`) and `DBA_…` views, which need `SELECT_CATALOG_ROLE` (or a grant on
//! each): without it Oracle says the view does not exist, and [`refusal`]
//! says what is missing instead. Every name is under `SYS` (D-161).

use kerno_core::{AdminView, DbError, Error};

/// The query of `view`. Column 0 of the sessions is `sid,serial#`, which
/// `ALTER SYSTEM CANCEL SQL` and `KILL SESSION` take; the locks name the
/// waiting session first and the one in its way as `blocking_id`.
pub(crate) fn query(view: AdminView) -> String {
    match view {
        AdminView::Sessions => "\
SELECT s.sid || ',' || s.serial# AS \"id\",
       s.username AS \"user\",
       s.schemaname AS \"schema\",
       s.program AS \"application\",
       s.machine AS \"client\",
       CASE WHEN s.status = 'INACTIVE' AND s.taddr IS NULL THEN 'idle' ELSE LOWER(s.status) END AS \"state\",
       s.event AS \"waiting_on\",
       s.blocking_session AS \"blocked_by\",
       s.logon_time AS \"connected_at\",
       s.sql_exec_start AS \"statement_start\",
       CASE WHEN s.sid = SYS_CONTEXT('USERENV', 'SID') THEN 1 ELSE 0 END AS \"this_session\",
       q.sql_text AS \"statement\"
FROM SYS.V_$SESSION s
LEFT JOIN SYS.V_$SQL q ON q.sql_id = s.sql_id AND q.child_number = s.sql_child_number
WHERE s.type = 'USER'
ORDER BY CASE s.status WHEN 'ACTIVE' THEN 0 ELSE 1 END, s.sid"
            .into(),
        AdminView::Roles => "\
SELECT u.username AS \"role\",
       'USER' AS \"kind\",
       u.account_status AS \"status\",
       u.default_tablespace AS \"default_tablespace\",
       u.created AS \"created\",
       u.oracle_maintained AS \"oracle_maintained\",
       (SELECT LISTAGG(p.granted_role, ', ') WITHIN GROUP (ORDER BY p.granted_role)
        FROM SYS.DBA_ROLE_PRIVS p WHERE p.grantee = u.username) AS \"member_of\"
FROM SYS.DBA_USERS u
UNION ALL
SELECT r.role, 'ROLE', NULL, NULL, NULL, r.oracle_maintained,
       (SELECT LISTAGG(p.granted_role, ', ') WITHIN GROUP (ORDER BY p.granted_role)
        FROM SYS.DBA_ROLE_PRIVS p WHERE p.grantee = r.role)
FROM SYS.DBA_ROLES r
ORDER BY 6, 2 DESC, 1"
            .into(),
        AdminView::Grants => "\
SELECT p.grantee AS \"grantee\", 'OBJECT' AS \"kind\", p.owner AS \"schema\", p.table_name AS \"object\",
       p.privilege AS \"privilege\", p.grantable AS \"with_grant\", p.grantor AS \"granted_by\"
FROM SYS.DBA_TAB_PRIVS p
WHERE p.grantee NOT IN (SELECT username FROM SYS.DBA_USERS WHERE oracle_maintained = 'Y')
  AND p.grantee NOT IN (SELECT role FROM SYS.DBA_ROLES WHERE oracle_maintained = 'Y')
UNION ALL
SELECT s.grantee, 'SYSTEM', NULL, NULL, s.privilege, s.admin_option, NULL
FROM SYS.DBA_SYS_PRIVS s
WHERE s.grantee NOT IN (SELECT username FROM SYS.DBA_USERS WHERE oracle_maintained = 'Y')
  AND s.grantee NOT IN (SELECT role FROM SYS.DBA_ROLES WHERE oracle_maintained = 'Y')
UNION ALL
SELECT r.grantee, 'ROLE', NULL, NULL, r.granted_role, r.admin_option, NULL
FROM SYS.DBA_ROLE_PRIVS r
WHERE r.grantee NOT IN (SELECT username FROM SYS.DBA_USERS WHERE oracle_maintained = 'Y')
  AND r.grantee NOT IN (SELECT role FROM SYS.DBA_ROLES WHERE oracle_maintained = 'Y')
ORDER BY 1, 2, 3, 4, 5"
            .into(),
        AdminView::DatabaseSizes => "\
SELECT SYS_CONTEXT('USERENV', 'CON_NAME') AS \"database\",
       (SELECT SUM(f.bytes) FROM SYS.DBA_DATA_FILES f) AS \"size_bytes\",
       (SELECT SUM(s.bytes) FROM SYS.DBA_SEGMENTS s) AS \"used_bytes\",
       (SELECT value FROM SYS.NLS_DATABASE_PARAMETERS WHERE parameter = 'NLS_CHARACTERSET') AS \"character_set\"
FROM SYS.DUAL"
            .into(),
        // Each table with its own segment, its indexes' and its LOBs'.
        AdminView::TableSizes => "\
SELECT t.owner AS \"schema\",
       t.table_name AS \"table\",
       t.num_rows AS \"estimated_rows\",
       SUM(CASE WHEN s.segment_name = t.table_name THEN s.bytes ELSE 0 END) AS \"table_bytes\",
       SUM(CASE WHEN s.segment_type LIKE 'INDEX%' THEN s.bytes ELSE 0 END) AS \"index_bytes\",
       SUM(CASE WHEN s.segment_type LIKE 'LOB%' THEN s.bytes ELSE 0 END) AS \"lob_bytes\",
       SUM(s.bytes) AS \"total_bytes\"
FROM SYS.DBA_TABLES t, SYS.DBA_USERS u, SYS.DBA_SEGMENTS s
WHERE u.username = t.owner AND u.oracle_maintained = 'N' AND s.owner = t.owner
  AND (s.segment_name = t.table_name
    OR s.segment_name IN (SELECT i.index_name FROM SYS.DBA_INDEXES i
                          WHERE i.owner = t.owner AND i.table_name = t.table_name)
    OR s.segment_name IN (SELECT l.segment_name FROM SYS.DBA_LOBS l
                          WHERE l.owner = t.owner AND l.table_name = t.table_name)
    OR s.segment_name IN (SELECT l.index_name FROM SYS.DBA_LOBS l
                          WHERE l.owner = t.owner AND l.table_name = t.table_name))
GROUP BY t.owner, t.table_name, t.num_rows
ORDER BY \"total_bytes\" DESC, 1, 2"
            .into(),
        AdminView::Settings => "\
SELECT p.name AS \"name\",
       p.display_value AS \"value\",
       p.isdefault AS \"is_default\",
       p.ismodified AS \"modified\",
       p.issys_modifiable AS \"changeable\",
       p.description
FROM SYS.V_$PARAMETER p
ORDER BY p.name"
            .into(),
        // A waiting session names the one in its way (`BLOCKING_SESSION`);
        // the lock it waits for is its requested row of `V$LOCK`.
        AdminView::Locks => "\
SELECT w.sid || ',' || w.serial# AS \"waiting_id\",
       w.username AS \"waiting_user\",
       w.seconds_in_wait AS \"waited_seconds\",
       w.event AS \"waiting_on\",
       l.type AS \"lock_type\",
       DECODE(l.request, 1, 'NULL', 2, 'ROW SHARE', 3, 'ROW EXCLUSIVE', 4, 'SHARE',
              5, 'SHARE ROW EXCLUSIVE', 6, 'EXCLUSIVE', TO_CHAR(l.request)) AS \"lock_mode\",
       o.owner || '.' || o.object_name AS \"object\",
       wq.sql_text AS \"waiting_query\",
       b.sid || ',' || b.serial# AS \"blocking_id\",
       b.username AS \"blocking_user\",
       b.status AS \"blocking_state\",
       bq.sql_text AS \"blocking_query\"
FROM SYS.V_$SESSION w
JOIN SYS.V_$SESSION b ON b.sid = w.blocking_session
LEFT JOIN SYS.V_$LOCK l ON l.sid = w.sid AND l.request > 0
LEFT JOIN SYS.DBA_OBJECTS o ON o.object_id = w.row_wait_obj#
LEFT JOIN SYS.V_$SQL wq ON wq.sql_id = w.sql_id AND wq.child_number = w.sql_child_number
LEFT JOIN SYS.V_$SQL bq ON bq.sql_id = b.prev_sql_id AND bq.child_number = b.prev_child_number
WHERE w.blocking_session IS NOT NULL
ORDER BY w.seconds_in_wait DESC, w.sid"
            .into(),
    }
}

/// The words for `error` when `sql` is one of these views and Oracle said
/// the view does not exist or is not the user's to read.
pub(crate) fn refusal(sql: &str, error: Error) -> Error {
    let ours = ALL.iter().any(|view| query(*view) == sql);
    match error.db().and_then(|db| db.code.as_deref()) {
        Some("ORA-00942" | "ORA-01031") if ours => DbError::message(
            "Oracle shows this view only to a user with SELECT_CATALOG_ROLE (or SELECT on the V$ \
             and DBA_ views it reads): ask the database's administrator to grant it",
        )
        .into(),
        _ => error,
    }
}

const ALL: [AdminView; 7] = [
    AdminView::Sessions,
    AdminView::Roles,
    AdminView::Grants,
    AdminView::DatabaseSizes,
    AdminView::TableSizes,
    AdminView::Settings,
    AdminView::Locks,
];
