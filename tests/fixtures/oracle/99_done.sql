-- Marker read by the tests: the seed is complete.

WHENEVER SQLERROR EXIT SQL.SQLCODE
SET FEEDBACK OFF
ALTER SESSION SET CONTAINER = FREEPDB1;

CREATE TABLE kerno.kerno_seed_done (done NUMBER(1) PRIMARY KEY);
INSERT INTO kerno.kerno_seed_done VALUES (1);
COMMIT;
