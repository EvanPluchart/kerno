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
-- Other sessions' requests (the streaming tests, the admin views to come).
GRANT VIEW SERVER STATE TO kerno;
GO
