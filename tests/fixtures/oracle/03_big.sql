-- Kerno test fixture: 1,000,000 rows x 20 mixed columns, for the grid and
-- streaming benchmarks (mirrors tests/fixtures/postgres/03_big.sql, with
-- Oracle's types: no TIME type, so at_time is an INTERVAL DAY TO SECOND; no
-- arrays or inet, so arr is a VECTOR and ip a VARCHAR2). Deterministic.

WHENEVER SQLERROR EXIT SQL.SQLCODE
SET DEFINE OFF
SET FEEDBACK OFF
ALTER SESSION SET CONTAINER = FREEPDB1;

CREATE TABLE analytics.big_table NOLOGGING AS
WITH k AS (SELECT LEVEL AS n FROM dual CONNECT BY LEVEL <= 1000),
     s AS (SELECT (a.n - 1) * 1000 + b.n AS g FROM k a CROSS JOIN k b)
SELECT CAST(g AS NUMBER(19))                                                   AS id,
       CAST(MOD(g, 1000) AS NUMBER(10))                                        AS bucket,
       CAST(MOD(g, 32767) AS NUMBER(5))                                        AS small,
       LOWER(RAWTOHEX(STANDARD_HASH(TO_CHAR(g), 'MD5')))                       AS hash,
       CAST('user_' || MOD(g, 50000) AS VARCHAR2(20))                          AS username,
       CAST(g * 1.5 AS NUMBER(14, 2))                                          AS amount,
       TO_BINARY_DOUBLE(MOD(g, 9973) / 7)                                      AS score,
       TO_BINARY_FLOAT(g / 3)                                                  AS ratio,
       CASE WHEN MOD(g, 2) = 0 THEN TRUE ELSE FALSE END                        AS is_even,
       DATE '2020-01-01' + MOD(g, 2000)                                        AS day,
       NUMTODSINTERVAL(MOD(g, 86400), 'SECOND')                                AS at_time,
       CAST(TIMESTAMP '2020-01-01 00:00:00' + NUMTODSINTERVAL(g, 'SECOND') AS TIMESTAMP(0)) AS created,
       TIMESTAMP '2020-01-01 00:00:00 +00:00' + NUMTODSINTERVAL(g, 'MINUTE')   AS seen_at,
       CAST(CASE WHEN MOD(g, 10) = 0 THEN NULL ELSE 'note ' || g END AS VARCHAR2(20)) AS note,
       STANDARD_HASH('uid' || g, 'MD5')                                        AS uid_raw,
       JSON_OBJECT('k' VALUE MOD(g, 100), 'tag' VALUE 'x' || MOD(g, 7) RETURNING JSON) AS doc,
       TO_VECTOR('[' || MOD(g, 3) || ',' || MOD(g, 5) || ',' || MOD(g, 7) || ']', 3, INT8) AS arr,
       CAST('10.' || MOD(g, 256) || '.' || MOD(TRUNC(g / 256), 256) || '.1' AS VARCHAR2(15)) AS ip,
       CAST(CASE MOD(g, 3) WHEN 0 THEN 'sad' WHEN 1 THEN 'ok' ELSE 'happy' END AS VARCHAR2(5)) AS mood,
       CAST(RPAD(CHR(97 + MOD(g, 26)), 1 + MOD(g, 40), CHR(97 + MOD(g, 26))) AS VARCHAR2(40)) AS padding
FROM s;

ALTER TABLE analytics.big_table ADD CONSTRAINT big_table_pk PRIMARY KEY (id);
CREATE INDEX analytics.big_table_bucket_idx ON analytics.big_table (bucket);

BEGIN
    DBMS_STATS.GATHER_SCHEMA_STATS('SHOP');
    DBMS_STATS.GATHER_SCHEMA_STATS('ANALYTICS');
END;
/
