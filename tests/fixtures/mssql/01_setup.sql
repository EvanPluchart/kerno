-- Kerno test fixture: SQL Server's database and login (K88). Run as sa by
-- scripts/test-env.sh; running it again changes nothing.
IF DB_ID(N'kerno') IS NULL
    CREATE DATABASE kerno;
GO
-- The tests' login, without SQL Server's password complexity rule.
IF SUSER_ID(N'kerno') IS NULL
    CREATE LOGIN kerno WITH PASSWORD = N'kerno_test_pw', CHECK_POLICY = OFF,
        DEFAULT_DATABASE = kerno;
GO
-- The login owns the database: it is `dbo` there.
IF NOT EXISTS (SELECT 1 FROM sys.databases WHERE name = N'kerno' AND owner_sid = SUSER_SID(N'kerno'))
    ALTER AUTHORIZATION ON DATABASE::kerno TO kerno;
GO
-- Other sessions' requests (the streaming tests, the admin views), and
-- `KILL` of a session the tests opened (K88 S3: terminate in the admin view).
GRANT VIEW SERVER STATE TO kerno;
GO
GRANT ALTER ANY CONNECTION TO kerno;
GO
-- Databases of the tests' own (K88 S2/S3: a second database's tree, the DDL
-- round trip): the login may create databases, and the trigger below keeps it
-- to names starting with `kerno_test_`, for creating and for dropping, so it
-- can neither make another nor drop `kerno` itself. It owns what it creates.
USE master;
GO
GRANT CREATE ANY DATABASE TO kerno;
GO
CREATE OR ALTER TRIGGER kerno_test_databases_only ON ALL SERVER
FOR CREATE_DATABASE, DROP_DATABASE
AS
BEGIN
    SET NOCOUNT ON;
    IF ORIGINAL_LOGIN() = N'kerno'
        AND EVENTDATA().value(N'(/EVENT_INSTANCE/DatabaseName)[1]', N'sysname')
            NOT LIKE N'kerno[_]test[_]%'
    BEGIN
        ROLLBACK;
        THROW 50000, N'The kerno login may create and drop only databases named kerno_test_*.', 1;
    END
END;
GO
-- A login that may only read `kerno` (K88 S4): what a careful connection's
-- check of the login's rights finds without a warning (D-158).
IF SUSER_ID(N'kerno_reader') IS NULL
    CREATE LOGIN kerno_reader WITH PASSWORD = N'kerno_test_pw', CHECK_POLICY = OFF,
        DEFAULT_DATABASE = kerno;
GO
USE kerno;
GO
IF USER_ID(N'kerno_reader') IS NULL
    CREATE USER kerno_reader FOR LOGIN kerno_reader;
GO
IF IS_ROLEMEMBER(N'db_datareader', N'kerno_reader') = 0
    ALTER ROLE db_datareader ADD MEMBER kerno_reader;
GO
