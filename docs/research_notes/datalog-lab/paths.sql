--@ query reach from 1: recursive CTE
WITH RECURSIVE r(x) AS (SELECT 1 UNION SELECT e.y FROM r CROSS JOIN edge e WHERE e.x = r.x) SELECT count(*) FROM r;
--@ exec setup reach
CREATE TABLE reach(x INTEGER PRIMARY KEY, r INTEGER NOT NULL);
CREATE INDEX reach_r ON reach(r);
INSERT INTO reach VALUES (1, 0);
--@ rounds reach from 1: round column
INSERT OR IGNORE INTO reach SELECT e.y, {r1} FROM reach d CROSS JOIN edge e WHERE d.r = {r} AND e.x = d.x;
--@ query check reach
SELECT count(*), max(r) FROM reach;
--@ query one path to 777 (provenance by round)
WITH RECURSIVE b(x, r) AS (SELECT x, r FROM reach WHERE x = 777 UNION ALL SELECT (SELECT min(p.x) FROM edge e JOIN reach p ON p.x = e.x WHERE e.y = b.x AND p.r = b.r - 1), b.r - 1 FROM b WHERE b.r > 0) SELECT x, r FROM b;
--@ exec setup dist
CREATE TABLE dist(x INTEGER PRIMARY KEY, d INTEGER NOT NULL, r INTEGER NOT NULL);
CREATE INDEX dist_r ON dist(r);
INSERT INTO dist VALUES (1, 0, 0);
--@ rounds shortest path: min-merge
INSERT INTO dist SELECT e.y, min(s.d + e.w), {r1} FROM dist s CROSS JOIN edge e WHERE s.r = {r} AND e.x = s.x GROUP BY e.y ON CONFLICT(x) DO UPDATE SET d = excluded.d, r = excluded.r WHERE excluded.d < dist.d;
--@ query check dist
SELECT count(*), sum(d) FROM dist;
--@ exec setup components
CREATE TABLE comp(x INTEGER PRIMARY KEY, d INTEGER NOT NULL, r INTEGER NOT NULL);
CREATE INDEX comp_r ON comp(r);
INSERT INTO comp SELECT x, x, 0 FROM (SELECT x FROM edge UNION SELECT y FROM edge);
--@ rounds components: min-merge, both directions
INSERT INTO comp SELECT y, min(d), {r1} FROM (SELECT e.y AS y, s.d AS d FROM comp s CROSS JOIN edge e WHERE s.r = {r} AND e.x = s.x UNION ALL SELECT e.x, s.d FROM comp s CROSS JOIN edge e WHERE s.r = {r} AND e.y = s.x) GROUP BY y ON CONFLICT(x) DO UPDATE SET d = excluded.d, r = excluded.r WHERE excluded.d < comp.d;
--@ query check components
SELECT count(*), count(DISTINCT d), sum(d) FROM comp;
--@ query shortest path: recursive CTE (diverges)
WITH RECURSIVE s(x, d) AS (SELECT 1, 0 UNION SELECT e.y, s.d + e.w FROM s CROSS JOIN edge e WHERE e.x = s.x) SELECT x, min(d) FROM s GROUP BY x;
