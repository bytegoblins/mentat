--@ exec setup 600-node chain
CREATE TABLE q1(x INTEGER NOT NULL, y INTEGER NOT NULL, UNIQUE(x, y));
CREATE TABLE q2(x INTEGER NOT NULL, y INTEGER NOT NULL, UNIQUE(x, y));
DELETE FROM chain WHERE y > 600;
INSERT INTO q1 SELECT x, y FROM chain;
INSERT INTO q2 SELECT x, y FROM chain;
--@ rowid q2 linear rule, delta on path only
INSERT OR IGNORE INTO q2 SELECT p.x, c.y FROM q2 p CROSS JOIN chain c WHERE p.rowid > {lo} AND p.rowid <= {hi} AND c.x = p.y;
--@ rowid q1 linear rule, OR of deltas (tiny-sqlite-datalog form)
INSERT OR IGNORE INTO q1 SELECT p.x, c.y FROM q1 p, chain c WHERE c.x = p.y AND (p.rowid > {lo} OR c.rowid > {lo});
--@ query check
SELECT (SELECT count(*) FROM q1), (SELECT count(*) FROM q2);
