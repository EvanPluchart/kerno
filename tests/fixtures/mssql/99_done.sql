-- Marker read by scripts/test-env.sh: the seed is complete.
USE kerno;
GO
IF OBJECT_ID(N'dbo.kerno_seed_done', N'U') IS NULL
BEGIN
    CREATE TABLE dbo.kerno_seed_done (done int NOT NULL PRIMARY KEY);
    INSERT INTO dbo.kerno_seed_done VALUES (1);
END;
GO
