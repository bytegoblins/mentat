--@ exec text relation with its own FTS index
CREATE TABLE note(id INTEGER PRIMARY KEY, author INTEGER NOT NULL, body TEXT NOT NULL);
INSERT INTO note VALUES (1, 10, 'the harbor at night'), (2, 11, 'sea and harbor'), (3, 10, 'mountain road');
CREATE INDEX note_fts ON note USING fts (body);
--@ query match joined to a relation
SELECT h.id, h.author, p.identifier FROM (SELECT id, author, fts_score(body, 'harbor') AS s FROM note WHERE fts_match(body, 'harbor')) h JOIN pokemon p ON p.id = h.author;
