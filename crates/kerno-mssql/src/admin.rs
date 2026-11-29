//! SQL Server's administrative views (K88, part S3): plain queries the app
//! shows in the results grid. Sessions and their requests as DBeaver
//! Community's `SQLServerSessionManager` reads them (`sys.dm_exec_sessions`
//! joined to `sys.dm_exec_requests`, Apache-2.0); seeing other logins'
//! sessions takes `VIEW SERVER STATE`, without it a login sees its own.

use kerno_core::AdminView;

/// The query of `view`. Column 0 of the sessions is the id `KILL` takes;
/// the locks name the waiting session first and the one in its way as
/// `blocking_id`.
pub(crate) fn query(view: AdminView) -> String {
    match view {
        AdminView::Sessions => "\
SELECT s.session_id AS id,
       s.login_name AS [user],
       DB_NAME(s.database_id) AS [database],
       s.program_name AS application,
       s.host_name AS client,
       s.status AS state,
       r.command,
       r.wait_type AS waiting_on,
       NULLIF(r.blocking_session_id, 0) AS blocked_by,
       s.login_time AS connected_at,
       r.start_time AS statement_start,
       s.open_transaction_count AS open_transactions,
       CASE WHEN s.session_id = @@SPID THEN 1 ELSE 0 END AS this_session,
       t.text AS statement
FROM sys.dm_exec_sessions s
LEFT JOIN sys.dm_exec_requests r ON r.session_id = s.session_id
OUTER APPLY sys.dm_exec_sql_text(r.sql_handle) t
WHERE s.is_user_process = 1
ORDER BY CASE WHEN r.session_id IS NULL THEN 1 ELSE 0 END, s.session_id"
            .into(),
        // Logins and their server roles; the users of this database are
        // in `Grants`.
        AdminView::Roles => "\
SELECT p.name AS role,
       p.type_desc AS kind,
       CASE WHEN p.type IN ('S', 'U', 'G', 'E', 'X') THEN 1 ELSE 0 END AS can_login,
       p.is_disabled AS disabled,
       p.default_database_name AS default_database,
       p.create_date AS created,
       (SELECT r.name + N', ' FROM sys.server_role_members m
        JOIN sys.server_principals r ON r.principal_id = m.role_principal_id
        WHERE m.member_principal_id = p.principal_id ORDER BY r.name
        FOR XML PATH(''), TYPE).value('.', 'nvarchar(max)') AS member_of
FROM sys.server_principals p
WHERE p.name NOT LIKE N'##%' AND p.type IN ('S', 'U', 'G', 'R', 'E', 'X')
ORDER BY p.type, p.name"
            .into(),
        AdminView::Grants => "\
SELECT u.name AS grantee,
       p.class_desc AS kind,
       s.name AS [schema],
       COALESCE(o.name, sc.name, CASE WHEN p.class = 0 THEN DB_NAME() END) AS object,
       p.permission_name AS privilege,
       p.state_desc AS state,
       g.name AS granted_by
FROM sys.database_permissions p
JOIN sys.database_principals u ON u.principal_id = p.grantee_principal_id
LEFT JOIN sys.database_principals g ON g.principal_id = p.grantor_principal_id
LEFT JOIN sys.objects o ON p.class = 1 AND o.object_id = p.major_id
LEFT JOIN sys.schemas s ON s.schema_id = o.schema_id
LEFT JOIN sys.schemas sc ON p.class = 3 AND sc.schema_id = p.major_id
WHERE u.name NOT IN (N'public', N'guest') OR p.class <> 0
ORDER BY 1, 2, 3, 4, 5"
            .into(),
        // `sys.master_files` lists every database's files to a login that
        // may see them (`VIEW ANY DEFINITION`, `CREATE DATABASE`); the others
        // have no size.
        AdminView::DatabaseSizes => "\
SELECT d.name AS [database],
       SUSER_SNAME(d.owner_sid) AS owner,
       d.collation_name AS collation,
       d.state_desc AS state,
       f.bytes AS size_bytes,
       CAST(CAST(f.bytes / 1048576.0 AS decimal(18, 1)) AS nvarchar(32)) + N' MB' AS size
FROM sys.databases d
OUTER APPLY (SELECT SUM(CAST(m.size AS bigint)) * 8192 AS bytes FROM sys.master_files m
             WHERE m.database_id = d.database_id) f
ORDER BY f.bytes DESC, d.name"
            .into(),
        AdminView::TableSizes => "\
SELECT s.name AS [schema],
       t.name AS [table],
       (SELECT SUM(p.rows) FROM sys.partitions p
        WHERE p.object_id = t.object_id AND p.index_id IN (0, 1)) AS estimated_rows,
       z.table_bytes,
       z.total_bytes - z.table_bytes AS index_bytes,
       z.total_bytes,
       CAST(CAST(z.total_bytes / 1048576.0 AS decimal(18, 1)) AS nvarchar(32)) + N' MB' AS total
FROM sys.tables t
JOIN sys.schemas s ON s.schema_id = t.schema_id
CROSS APPLY (
    SELECT SUM(a.total_pages) * 8192 AS total_bytes,
           SUM(CASE WHEN p.index_id IN (0, 1) THEN a.total_pages ELSE 0 END) * 8192 AS table_bytes
    FROM sys.partitions p
    JOIN sys.allocation_units a
      ON a.container_id = CASE WHEN a.type = 2 THEN p.partition_id ELSE p.hobt_id END
    WHERE p.object_id = t.object_id
) z
WHERE t.is_ms_shipped = 0
ORDER BY z.total_bytes DESC, 1, 2"
            .into(),
        AdminView::Settings => "\
SELECT c.name,
       CAST(c.value_in_use AS nvarchar(64)) AS value,
       CAST(c.value AS nvarchar(64)) AS configured,
       CAST(c.minimum AS nvarchar(64)) AS minimum,
       CAST(c.maximum AS nvarchar(64)) AS maximum,
       c.is_dynamic AS dynamic,
       c.is_advanced AS advanced,
       c.description
FROM sys.configurations c
ORDER BY c.name"
            .into(),
        // A waiting request names the session in its way: the lock it
        // waits for is its ungranted row of `sys.dm_tran_locks`.
        AdminView::Locks => "\
SELECT w.session_id AS waiting_id,
       ws.login_name AS waiting_user,
       DB_NAME(w.database_id) AS [database],
       w.wait_time / 1000 AS waited_seconds,
       l.request_mode AS lock_mode,
       l.resource_type AS resource,
       COALESCE(
           CASE WHEN l.resource_type = 'OBJECT' THEN
               OBJECT_SCHEMA_NAME(CAST(l.resource_associated_entity_id AS int), l.resource_database_id)
               + N'.' + OBJECT_NAME(CAST(l.resource_associated_entity_id AS int), l.resource_database_id)
           END,
           -- A row or a page: its partition's table (in this database).
           (SELECT TOP (1) OBJECT_SCHEMA_NAME(p.object_id) + N'.' + OBJECT_NAME(p.object_id)
            FROM sys.partitions p
            WHERE p.hobt_id = l.resource_associated_entity_id AND l.resource_database_id = DB_ID()),
           l.resource_description) AS object,
       wt.text AS waiting_query,
       w.blocking_session_id AS blocking_id,
       bs.login_name AS blocking_user,
       bs.status AS blocking_state,
       bt.text AS blocking_query
FROM sys.dm_exec_requests w
JOIN sys.dm_exec_sessions ws ON ws.session_id = w.session_id
LEFT JOIN sys.dm_exec_sessions bs ON bs.session_id = w.blocking_session_id
LEFT JOIN sys.dm_exec_connections bc ON bc.session_id = w.blocking_session_id
OUTER APPLY sys.dm_exec_sql_text(w.sql_handle) wt
OUTER APPLY sys.dm_exec_sql_text(bc.most_recent_sql_handle) bt
OUTER APPLY (SELECT TOP (1) k.request_mode, k.resource_type, k.resource_description,
                    k.resource_associated_entity_id, k.resource_database_id
             FROM sys.dm_tran_locks k
             WHERE k.request_session_id = w.session_id AND k.request_status = 'WAIT') l
WHERE w.blocking_session_id <> 0
ORDER BY w.wait_time DESC, w.session_id"
            .into(),
    }
}
