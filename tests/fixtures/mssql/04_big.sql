-- Kerno test fixture: 1,000,000 rows x 20 mixed columns, for the grid and
-- streaming tests (K88). Deterministic; made only when it is missing.
USE kerno;
GO
SET NOCOUNT ON;
GO
IF OBJECT_ID(N'analytics.big_table', N'U') IS NULL
BEGIN
    WITH n AS (
        SELECT TOP (1000000) CAST(ROW_NUMBER() OVER (ORDER BY (SELECT NULL)) AS bigint) AS g
        FROM sys.all_columns a CROSS JOIN sys.all_columns b CROSS JOIN sys.all_columns c
    )
    SELECT ISNULL(g, 0)                                                        AS id,
           CAST(g % 1000 AS int)                                               AS bucket,
           CAST(g % 32767 AS smallint)                                         AS small,
           CONVERT(char(32), HASHBYTES('MD5', CAST(g AS varchar(20))), 2)      AS hash,
           CONCAT('user_', g % 50000)                                          AS username,
           CAST(g * 1.5 AS decimal(14, 2))                                     AS amount,
           CAST((g % 9973) / 7.0 AS float)                                     AS score,
           CAST(g / 3.0 AS real)                                               AS ratio,
           CAST(CASE WHEN g % 2 = 0 THEN 1 ELSE 0 END AS bit)                  AS is_even,
           DATEADD(day, CAST(g % 2000 AS int), CAST('2020-01-01' AS date))     AS day,
           CAST(DATEADD(second, CAST(g % 86400 AS int), CAST('00:00:00' AS time(0))) AS time(0)) AS at_time,
           DATEADD(second, CAST(g AS int), CAST('2020-01-01' AS datetime2(0))) AS created,
           DATEADD(minute, CAST(g AS int), CAST('2020-01-01 00:00:00 +00:00' AS datetimeoffset(0))) AS seen_at,
           CASE WHEN g % 10 = 0 THEN NULL ELSE CONCAT(N'note ', g) END         AS note,
           CAST(HASHBYTES('MD5', CONCAT('uid', g)) AS uniqueidentifier)         AS uid,
           CONCAT(N'{"k":', g % 100, N',"tag":"x', g % 7, N'"}')               AS doc,
           CAST(HASHBYTES('MD5', CONCAT('bin', g)) AS varbinary(16))            AS bytes,
           CONCAT('10.', g % 256, '.', (g / 256) % 256, '.1')                  AS ip,
           CHOOSE(CAST(1 + g % 3 AS int), 'sad', 'ok', 'happy')                AS mood,
           REPLICATE(CHAR(97 + CAST(g % 26 AS int)), CAST(1 + g % 40 AS int))   AS padding
    INTO analytics.big_table
    FROM n;
    ALTER TABLE analytics.big_table ADD CONSTRAINT big_table_pkey PRIMARY KEY (id);
    CREATE INDEX big_table_bucket_idx ON analytics.big_table (bucket);
END;
GO
