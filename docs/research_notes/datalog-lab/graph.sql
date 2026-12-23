--@ query closure chain: recursive CTE
WITH RECURSIVE p(x, y) AS (SELECT x, y FROM chain UNION SELECT p.x, c.y FROM p JOIN chain c ON c.x = p.y) SELECT count(*), sum(x), sum(y) FROM p;
--@ exec setup closure tables
CREATE TABLE p1(x INTEGER NOT NULL, y INTEGER NOT NULL, UNIQUE(x, y));
CREATE TABLE p2(x INTEGER NOT NULL, y INTEGER NOT NULL, UNIQUE(x, y));
CREATE TABLE d2(x INTEGER NOT NULL, y INTEGER NOT NULL, UNIQUE(x, y));
CREATE TABLE n2(x INTEGER NOT NULL, y INTEGER NOT NULL, UNIQUE(x, y));
INSERT INTO p1 SELECT x, y FROM chain;
INSERT INTO p2 SELECT x, y FROM chain;
INSERT INTO d2 SELECT x, y FROM chain;
--@ rowid p1 closure chain: rowid delta
INSERT OR IGNORE INTO p1 SELECT p.x, c.y FROM p1 p CROSS JOIN chain c WHERE p.rowid > {lo} AND p.rowid <= {hi} AND c.x = p.y;
--@ rounds closure chain: delta tables
DELETE FROM n2;
INSERT OR IGNORE INTO n2 SELECT d.x, c.y FROM d2 d CROSS JOIN chain c WHERE c.x = d.y AND NOT EXISTS (SELECT 1 FROM p2 WHERE p2.x = d.x AND p2.y = c.y);
DELETE FROM d2;
INSERT INTO d2 SELECT x, y FROM n2;
INSERT INTO p2 SELECT x, y FROM n2;
--@ query check rowid delta
SELECT count(*), sum(x), sum(y) FROM p1;
--@ query check delta tables
SELECT count(*), sum(x), sum(y) FROM p2;
--@ exec add edge 1000->1001: first delta round
INSERT INTO chain VALUES (1000, 1001);
INSERT OR IGNORE INTO p1 VALUES (1000, 1001);
INSERT OR IGNORE INTO p1 SELECT p.x, 1001 FROM p1 p WHERE p.y = 1000;
--@ query check after add
SELECT count(*) FROM p1;
--@ exec setup nonlinear
CREATE TABLE q1(x INTEGER NOT NULL, y INTEGER NOT NULL, UNIQUE(x, y));
CREATE TABLE q2(x INTEGER NOT NULL, y INTEGER NOT NULL, UNIQUE(x, y));
INSERT INTO q1 SELECT x, y FROM chain WHERE y <= 120;
INSERT INTO q2 SELECT x, y FROM chain WHERE y <= 120;
CREATE INDEX q1y ON q1(y);
CREATE INDEX q2y ON q2(y);
--@ rowid q1 nonlinear: one rule, OR of deltas
INSERT OR IGNORE INTO q1 SELECT a.x, b.y FROM q1 a, q1 b WHERE a.y = b.x AND (a.rowid > {lo} OR b.rowid > {lo});
--@ rowid q2 nonlinear: one rule per delta
INSERT OR IGNORE INTO q2 SELECT a.x, b.y FROM q2 a CROSS JOIN q2 b WHERE a.rowid > {lo} AND a.rowid <= {hi} AND b.x = a.y AND b.rowid <= {hi};
INSERT OR IGNORE INTO q2 SELECT a.x, b.y FROM q2 b CROSS JOIN q2 a WHERE b.rowid > {lo} AND b.rowid <= {hi} AND a.y = b.x AND a.rowid <= {lo};
--@ query check nonlinear OR
SELECT count(*), sum(x), sum(y) FROM q1;
--@ query check nonlinear split
SELECT count(*), sum(x), sum(y) FROM q2;
--@ plan nonlinear OR
SELECT a.x, b.y FROM q1 a, q1 b WHERE a.y = b.x AND (a.rowid > 5 OR b.rowid > 5);
